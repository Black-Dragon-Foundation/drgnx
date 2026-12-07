;; Adapted from the highlights of tree-sitter/tree-sitter-css@6a442a3cf461b0ce275339e5afa178693484c927 (queries/highlights.scm).
;; Only the patterns inside the portable predicate subset are kept (eq?, match?, any-of?, not-eq?, not-match?):
;; 0 pattern(s) using another predicate or a non-portable regexp were left out.

(comment) @comment

(tag_name) @tag

(nesting_selector) @tag

(universal_selector) @tag

"~" @operator

">" @operator

"+" @operator

"-" @operator

"*" @operator

"/" @operator

"=" @operator

"^=" @operator

"|=" @operator

"~=" @operator

"$=" @operator

"*=" @operator

"and" @operator

"or" @operator

"not" @operator

"only" @operator

(attribute_selector (plain_value) @string)

(pseudo_element_selector (tag_name) @attribute)

(pseudo_class_selector (class_name) @attribute)

(class_name) @property

(id_name) @property

(namespace_name) @property

(property_name) @property

(feature_name) @property

(attribute_name) @attribute

(function_name) @function

((property_name) @variable
 (#match? @variable "^--"))

((plain_value) @variable
 (#match? @variable "^--"))

"@media" @keyword

"@import" @keyword

"@charset" @keyword

"@namespace" @keyword

"@supports" @keyword

"@keyframes" @keyword

(at_keyword) @keyword

(to) @keyword

(from) @keyword

(important) @keyword

(string_value) @string

(color_value) @string.special

(integer_value) @number

(float_value) @number

(unit) @type

"#" @punctuation.delimiter

"," @punctuation.delimiter

":" @punctuation.delimiter
