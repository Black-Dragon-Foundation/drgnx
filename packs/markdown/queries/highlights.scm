;; Adapted from the highlights of tree-sitter-grammars/tree-sitter-markdown@a17750cc77a990ed1995a148dc1fc32acc6929eb
;; (tree-sitter-markdown/queries/highlights.scm). The upstream capture names have no colour in the editor, so each pattern
;; has a name that has one. 0 pattern(s) using another predicate or a non-portable regexp were left out.

(atx_heading
  (inline) @keyword.title)

(setext_heading
  (paragraph) @keyword.title)

[
  (atx_h1_marker)
  (atx_h2_marker)
  (atx_h3_marker)
  (atx_h4_marker)
  (atx_h5_marker)
  (atx_h6_marker)
  (setext_h1_underline)
  (setext_h2_underline)
] @punctuation.special

[
  (link_title)
  (indented_code_block)
  (fenced_code_block)
] @string.literal

(fenced_code_block_delimiter) @punctuation.delimiter

(link_destination) @constant.uri

(link_label) @function.reference

; the marks of a list have the colour of a keyword: punctuation is nearly the text's
[
  (list_marker_plus)
  (list_marker_minus)
  (list_marker_star)
  (list_marker_dot)
  (list_marker_parenthesis)
] @keyword.list

(thematic_break) @punctuation.special

[
  (block_continuation)
  (block_quote_marker)
] @punctuation.special

(backslash_escape) @string.escape
