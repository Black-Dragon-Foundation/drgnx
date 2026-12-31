; What a top-level Luau statement defines.
(function_declaration name: (method_index_expression method: (identifier) @name)) @definition.method
(function_declaration name: (dot_index_expression field: (identifier) @name)) @definition.method
(function_declaration name: (identifier) @name) @definition.function
((type_definition name: (_) @name) @definition.type
 (#set! drgnx.split))
(variable_declaration
  (assignment_statement
    (variable_list . name: (identifier) @name)
    (expression_list . value: (function_definition)))) @definition.function
