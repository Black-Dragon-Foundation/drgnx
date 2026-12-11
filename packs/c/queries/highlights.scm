;; Adapted from the highlights of tree-sitter/tree-sitter-c@3aa2995549d5d8b26928e8d3fa2770fd4327414e (queries/highlights.scm).
;; Only the patterns inside the portable predicate subset are kept (eq?, match?, any-of?, not-eq?, not-match?):
;; 1 pattern(s) using another predicate or a non-portable regexp were left out.

(identifier) @variable

"break" @keyword

"case" @keyword

"const" @keyword

"continue" @keyword

"default" @keyword

"do" @keyword

"else" @keyword

"enum" @keyword

"extern" @keyword

"for" @keyword

"if" @keyword

"inline" @keyword

"return" @keyword

"sizeof" @keyword

"static" @keyword

"struct" @keyword

"switch" @keyword

"typedef" @keyword

"union" @keyword

"volatile" @keyword

"while" @keyword

"#define" @keyword

"#elif" @keyword

"#else" @keyword

"#endif" @keyword

"#if" @keyword

"#ifdef" @keyword

"#ifndef" @keyword

"#include" @keyword

(preproc_directive) @keyword

"--" @operator

"-" @operator

"-=" @operator

"->" @operator

"=" @operator

"!=" @operator

"*" @operator

"&" @operator

"&&" @operator

"+" @operator

"++" @operator

"+=" @operator

"<" @operator

"==" @operator

">" @operator

"||" @operator

"." @delimiter

";" @delimiter

(string_literal) @string

(system_lib_string) @string

(null) @constant

(number_literal) @number

(char_literal) @number

(field_identifier) @property

(statement_identifier) @label

(type_identifier) @type

(primitive_type) @type

(sized_type_specifier) @type

(call_expression
  function: (identifier) @function)

(call_expression
  function: (field_expression
    field: (field_identifier) @function))

(function_declarator
  declarator: (identifier) @function)

(preproc_function_def
  name: (identifier) @function.special)

(comment) @comment
