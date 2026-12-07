; ADT definitions

(struct_item
    name: (type_identifier) @name) @definition.class

(enum_item
    name: (type_identifier) @name) @definition.class

(union_item
    name: (type_identifier) @name) @definition.class

; type aliases

(type_item
    name: (type_identifier) @name) @definition.class

; method definitions

(declaration_list
    (function_item
        name: (identifier) @name) @definition.method)

; function definitions

(function_item
    name: (identifier) @name) @definition.function

; trait definitions
(trait_item
    name: (type_identifier) @name) @definition.interface

; module definitions
(mod_item
    name: (identifier) @name) @definition.module

; macro definitions

(macro_definition
    name: (identifier) @name) @definition.macro

; references

(call_expression
    function: (identifier) @name) @reference.call

(call_expression
    function: (field_expression
        field: (field_identifier) @name)) @reference.call

(call_expression
    function: (scoped_identifier
        name: (identifier) @name)) @reference.call

(call_expression
    function: (generic_function
        function: (identifier) @name)) @reference.call

(call_expression
    function: (generic_function
        function: (scoped_identifier
            name: (identifier) @name))) @reference.call

(macro_invocation
    macro: (identifier) @name) @reference.call

; a call inside a macro's tokens (`assert!(f(x))`): a name right before a parenthesised token tree
(token_tree
    (identifier) @name
    .
    (token_tree)) @reference.call

; a function passed as a value: a lone name among a call's arguments (`Some(on_hold)`, a callback) or cast
; (`on_hold as Callback`)
(arguments
    (identifier) @name) @reference.call

(type_cast_expression
    value: (identifier) @name) @reference.call

; fields: read, set in a struct literal (also as its shorthand), matched in a pattern
(field_expression
    field: (field_identifier) @name) @reference.field

(field_initializer
    field: (field_identifier) @name) @reference.field

(shorthand_field_initializer
    (identifier) @name) @reference.field

(field_pattern
    name: (field_identifier) @name) @reference.field

; constants and statics as values: an upper-case name, alone, through a path, or in a macro's tokens
((identifier) @name
    (#match? @name "^[A-Z][A-Z0-9_]+$")) @reference.constant

(scoped_identifier
    name: (identifier) @name
    (#match? @name "^[A-Z][A-Z0-9_]+$")) @reference.constant

; types: a type named as a type (a parameter, a return type, a struct literal, a generic argument, a bound; its own
; definition's name is inside the definition, which the usages leave out), and a capitalised path qualifier
; (`TreeSpec::main()`, `Kind::Rust`)
(type_identifier) @name @reference.type

(scoped_identifier
    path: (identifier) @name
    (#match? @name "^[A-Z]")
    (#not-eq? @name "Self")) @reference.type

; a capitalised qualifier inside a macro's tokens (`vec![DocSource::new(e)]`): a name right before `::`
(token_tree
    (identifier) @name
    .
    "::"
    (#match? @name "^[A-Z]")) @reference.type

; a capitalised qualifier reached through modules (`engine::KeepWarm::Always`, `sources::DocSource::new`)
(scoped_identifier
    path: (scoped_identifier
        name: (identifier) @name
        (#match? @name "^[A-Z]"))) @reference.type

; every segment of a path is a use, called or not: `Params::Variant` in a pattern, an expression or a type position
; uses both names, `a::b::C` each of its three (`self`, `super` and `crate` are nodes of their own, never a name)
(scoped_identifier
    name: (identifier) @name) @reference.path

(scoped_identifier
    path: (identifier) @name) @reference.path

(scoped_type_identifier
    path: (identifier) @name) @reference.path

; implementations

(impl_item
    trait: (type_identifier) @name) @reference.implementation

(impl_item
    type: (type_identifier) @name
    !trait) @reference.implementation
