;; Adapted from the highlights of tree-sitter/tree-sitter-ruby@71bd32fb7607035768799732addba884a37a6210 (queries/highlights.scm).
;; Only the patterns inside the portable predicate subset are kept (eq?, match?, any-of?, not-eq?, not-match?):
;; 2 pattern(s) using another predicate or a non-portable regexp were left out.

(identifier) @variable

[
  "alias"
  "and"
  "begin"
  "break"
  "case"
  "class"
  "def"
  "do"
  "else"
  "elsif"
  "end"
  "ensure"
  "for"
  "if"
  "in"
  "module"
  "next"
  "or"
  "rescue"
  "retry"
  "return"
  "then"
  "unless"
  "until"
  "when"
  "while"
  "yield"
] @keyword

((identifier) @keyword
 (#match? @keyword "^(private|protected|public)$"))

(constant) @constructor

"defined?" @function.method.builtin

(call
  method: [(identifier) (constant)] @function.method)

((identifier) @function.method.builtin
 (#eq? @function.method.builtin "require"))

(alias (identifier) @function.method)

(setter (identifier) @function.method)

(method name: [(identifier) (constant)] @function.method)

(singleton_method name: [(identifier) (constant)] @function.method)

[
  (class_variable)
  (instance_variable)
] @property

((identifier) @constant.builtin
 (#match? @constant.builtin "^__(FILE|LINE|ENCODING)__$"))

(file) @constant.builtin

(line) @constant.builtin

(encoding) @constant.builtin

(hash_splat_nil
  "**" @operator) @constant.builtin

[
  (self)
  (super)
] @variable.builtin

(block_parameter (identifier) @variable.parameter)

(block_parameters (identifier) @variable.parameter)

(destructured_parameter (identifier) @variable.parameter)

(hash_splat_parameter (identifier) @variable.parameter)

(lambda_parameters (identifier) @variable.parameter)

(method_parameters (identifier) @variable.parameter)

(splat_parameter (identifier) @variable.parameter)

(keyword_parameter name: (identifier) @variable.parameter)

(optional_parameter name: (identifier) @variable.parameter)

[
  (string)
  (bare_string)
  (subshell)
  (heredoc_body)
  (heredoc_beginning)
] @string

[
  (simple_symbol)
  (delimited_symbol)
  (hash_key_symbol)
  (bare_symbol)
] @string.special.symbol

(regex) @string.special.regex

(escape_sequence) @escape

[
  (integer)
  (float)
] @number

[
  (nil)
  (true)
  (false)
] @constant.builtin

(interpolation
  "#{" @punctuation.special
  "}" @punctuation.special) @embedded

(comment) @comment

[
"="
"=>"
"->"
] @operator

[
  ","
  ";"
  "."
] @punctuation.delimiter

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
  "%w("
  "%i("
] @punctuation.bracket
