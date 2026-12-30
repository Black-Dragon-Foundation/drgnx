;; Adapted from the highlights of tree-sitter-grammars/tree-sitter-markdown@a17750cc77a990ed1995a148dc1fc32acc6929eb
;; (tree-sitter-markdown-inline/queries/highlights.scm), for the second layer over each paragraph and table cell. The
;; upstream capture names have no colour in the editor, so each pattern has a name that has one. 0 pattern(s) using
;; another predicate or a non-portable regexp were left out.

[
  (code_span)
  (link_title)
] @string.literal

[
  (emphasis_delimiter)
  (code_span_delimiter)
] @punctuation.delimiter

(emphasis) @type.emphasis

(strong_emphasis) @constant.strong

[
  (link_destination)
  (uri_autolink)
] @constant.uri

[
  (link_label)
  (link_text)
  (image_description)
] @function.reference

[
  (backslash_escape)
  (hard_line_break)
] @string.escape

(image
  [
    "!"
    "["
    "]"
    "("
    ")"
  ] @punctuation.delimiter)

(inline_link
  [
    "["
    "]"
    "("
    ")"
  ] @punctuation.delimiter)

(shortcut_link
  [
    "["
    "]"
  ] @punctuation.delimiter)
