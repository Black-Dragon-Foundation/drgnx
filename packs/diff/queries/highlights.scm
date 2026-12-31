;; Adapted from the highlights of tree-sitter-grammars/tree-sitter-diff@3f1a49f4033c037654cae6c5826d0d4a447f53cc.
;; Predicates outside #eq?, #match?, #any-of?, #not-eq? and #not-match? were rewritten or left out.

(comment) @comment @spell

[
  (addition)
  (new_file)
] @diff.plus

[
  (deletion)
  (old_file)
] @diff.minus

(change) @diff.delta

(commit) @constant

(location) @attribute

(command
  "diff" @function
  (argument) @variable.parameter)

(filename) @string.special.path

(special) @string.special

"\\" @punctuation.special

(mode) @number

([
  ".."
  "+"
  "++"
  "+++"
  "++++"
  ">"
  "-"
  "--"
  "---"
  "----"
  "<"
  "!"
] @punctuation.special
  )

[
  (binary_change)
  (similarity)
  (dissimilarity)
  (file_change)
] @label

(index
  "index" @keyword)

(similarity
  (score) @number
  "%" @number)

(dissimilarity
  (score) @number
  "%" @number)

(binary_patch
  [
    "GIT"
    "binary"
    "patch"
  ] @label)

(binary_hunk
  [
    "literal"
    "delta"
  ] @keyword
  (size) @number)

forward: (binary_hunk
  (payload) @diff.plus)

reverse: (binary_hunk
  (payload) @diff.minus)
