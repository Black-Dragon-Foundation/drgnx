;; Adapted from the highlights of pnx/tree-sitter-dotenv@a8c8c604a4a63f670199bd55c09cebb4b3f5a9b3.
;; Predicates outside #eq?, #match?, #any-of?, #not-eq? and #not-match? were rewritten or left out.

"=" @operator

"export" @keyword

(comment) @comment

(boolean) @constant

(number) @number

[
  (string)
  (value)
] @string

[
  (identifier)
  (variable)
] @variable
