;; Colours for GraphQL, written for drgnx from the node names of joowani/tree-sitter-graphql.

(comment) @comment

[
  (string_value)
] @string

(description) @comment

[
  (int_value)
  (float_value)
] @number

[
  (boolean_value)
  (null_value)
] @constant

[
  "query"
  "mutation"
  "subscription"
  "fragment"
  "on"
  "schema"
  "scalar"
  "type"
  "interface"
  "union"
  "enum"
  "input"
  "extend"
  "implements"
  "directive"
  "repeatable"
] @keyword

(named_type
  (name) @type)

(object_type_definition
  (name) @type)

(interface_type_definition
  (name) @type)

(union_type_definition
  (name) @type)

(enum_type_definition
  (name) @type)

(input_object_type_definition
  (name) @type)

(scalar_type_definition
  (name) @type)

(field
  (name) @function)

(field_definition
  (name) @property)

(directive
  "@" @punctuation.special
  (name) @function)

(argument
  (name) @property)

(variable
  "$" @punctuation.special
  (name) @variable)

(enum_value
  (name) @constant)

[
  "("
  ")"
  "["
  "]"
  "{"
  "}"
] @punctuation.bracket

[
  "!"
  ":"
  "="
  "|"
  "&"
  "..."
] @punctuation.delimiter
