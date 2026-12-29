;; Adapted from the highlights of tree-sitter/tree-sitter-rust@18b0515fca567f5a10aee9978c6d2640e878671a (queries/highlights.scm).
;; Only the patterns inside the portable predicate subset are kept (eq?, match?, any-of?, not-eq?, not-match?):
;; 1 pattern(s) using another predicate or a non-portable regexp were left out.

(type_identifier) @type

(primitive_type) @type.builtin

(field_identifier) @property

;; a name with a capital first letter and a small one: a variant or a tuple struct (a constant in capitals is not one)
((identifier) @type
 (#match? @type "^[A-Z].*[a-z]"))

((scoped_identifier
  path: (identifier) @type)
 (#match? @type "^[A-Z]"))

((scoped_identifier
  path: (scoped_identifier
    name: (identifier) @type))
 (#match? @type "^[A-Z]"))

((scoped_identifier
  path: (identifier) @type.builtin)
 (#any-of? @type.builtin "bool" "char" "f32" "f64" "i8" "i16" "i32" "i64" "i128" "isize" "str" "u8" "u16" "u32" "u64" "u128" "usize"))

((scoped_type_identifier
  path: (identifier) @type)
 (#match? @type "^[A-Z]"))

((scoped_type_identifier
  path: (scoped_identifier
    name: (identifier) @type))
 (#match? @type "^[A-Z]"))

(struct_pattern
  type: (scoped_type_identifier
    name: (type_identifier) @type))

((call_expression
  function: (identifier) @function)
 (#not-match? @function "^[A-Z]"))

(call_expression
  function: (field_expression
    field: (field_identifier) @function.method))

(call_expression
  function: (scoped_identifier
    "::"
    name: (identifier) @function))

(generic_function
  function: (identifier) @function)

(generic_function
  function: (scoped_identifier
    name: (identifier) @function))

(generic_function
  function: (field_expression
    field: (field_identifier) @function.method))

(macro_invocation
  macro: (identifier) @function.macro
  "!" @function.macro)

(function_item (identifier) @function)

(function_signature_item (identifier) @function)

(line_comment) @comment

(block_comment) @comment

(line_comment (doc_comment)) @comment.documentation

(block_comment (doc_comment)) @comment.documentation

"(" @punctuation.bracket

")" @punctuation.bracket

"[" @punctuation.bracket

"]" @punctuation.bracket

"{" @punctuation.bracket

"}" @punctuation.bracket

(type_arguments
  "<" @punctuation.bracket
  ">" @punctuation.bracket)

(type_parameters
  "<" @punctuation.bracket
  ">" @punctuation.bracket)

"::" @punctuation.delimiter

":" @punctuation.delimiter

"." @punctuation.delimiter

"," @punctuation.delimiter

";" @punctuation.delimiter

(parameter (identifier) @variable.parameter)

(lifetime (identifier) @label)

"as" @keyword

"async" @keyword

"await" @keyword

"break" @keyword

"const" @keyword

"continue" @keyword

"default" @keyword

"dyn" @keyword

"else" @keyword

"enum" @keyword

"extern" @keyword

"fn" @keyword

"for" @keyword

"gen" @keyword

"if" @keyword

"impl" @keyword

"in" @keyword

"let" @keyword

"loop" @keyword

"macro_rules!" @keyword

"match" @keyword

"mod" @keyword

"move" @keyword

"pub" @keyword

"raw" @keyword

"ref" @keyword

"return" @keyword

"static" @keyword

"struct" @keyword

"trait" @keyword

"type" @keyword

"union" @keyword

"unsafe" @keyword

"use" @keyword

"where" @keyword

"while" @keyword

"yield" @keyword

(crate) @keyword

(mutable_specifier) @keyword

(use_list (self) @keyword)

(scoped_use_list (self) @keyword)

(scoped_identifier (self) @keyword)

(super) @keyword

(self) @variable.builtin

(char_literal) @string

(string_literal) @string

(raw_string_literal) @string

(boolean_literal) @constant.builtin

(integer_literal) @constant.builtin

(float_literal) @constant.builtin

(escape_sequence) @escape

(attribute_item) @attribute

(inner_attribute_item) @attribute

"*" @operator

"&" @operator

"'" @operator
