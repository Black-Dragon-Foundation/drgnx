;; Adapted from the highlights of tree-sitter-grammars/tree-sitter-csv@8a3fa76c436c7774b65318ab3471678637169398.
;; Predicates outside #eq?, #match?, #any-of?, #not-eq? and #not-match? were rewritten or left out.

(text) @string

(number) @number

(float) @number.float

(boolean) @boolean

"," @punctuation.delimiter
