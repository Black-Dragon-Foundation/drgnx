; Definitions
(function_declaration
  name: (identifier) @name) @definition.function

(function_declaration
  name: (dot_index_expression field: (identifier) @name)) @definition.method

(function_declaration
  name: (method_index_expression method: (identifier) @name)) @definition.method

(type_definition
  name: (_) @name) @definition.type

; References
(function_call
  name: (identifier) @name) @reference.call

(function_call
  name: (dot_index_expression field: (identifier) @name)) @reference.call

(function_call
  name: (method_index_expression method: (identifier) @name)) @reference.call

(dot_index_expression
  field: (identifier) @name) @reference.field

; a function passed as a value
(arguments
  (identifier) @name) @reference.call
