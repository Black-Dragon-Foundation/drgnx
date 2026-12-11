;; Adapted from the highlights of tree-sitter/tree-sitter-html@d9219ada6e1a2c8f0ab0304a8bd9ca4285ae0468 (queries/highlights.scm).
;; Only the patterns inside the portable predicate subset are kept (eq?, match?, any-of?, not-eq?, not-match?):
;; 0 pattern(s) using another predicate or a non-portable regexp were left out.

(tag_name) @tag

(erroneous_end_tag_name) @tag.error

(doctype) @constant

(attribute_name) @attribute

(attribute_value) @string

(comment) @comment

[
  "<"
  ">"
  "</"
  "/>"
] @punctuation.bracket
