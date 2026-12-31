;; Adapted from the highlights of the-mikedavis/tree-sitter-git-config@3a61756a81a86291a0f48e3eeeaa0692b9981aa9.
;; Predicates outside #eq?, #match?, #any-of?, #not-eq? and #not-match? were rewritten or left out.

(section_name) @tag

((section_name) @function.builtin
 (#eq? @function.builtin "include"))

((section_header
   (section_name) @function.builtin
   (subsection_name))
 (#eq? @function.builtin "includeIf"))

(variable (name) @property)
[(true) (false)] @constant.builtin
(integer) @number

[(string) (subsection_name)] @string

((string) @string.special.path
 (#match? @string.special.path "^(~|./|/)"))

[
  "["
  "]"
  "\""
] @punctuation.bracket

"=" @punctuation.delimiter

(comment) @comment
