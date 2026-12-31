; What a top-level Dart statement defines. The grammar has a function's signature and its body side by side, so the
; span of a function is its signature.
(class_definition) @container
(class_definition name: (identifier) @name) @definition.class
(extension_declaration) @container
(extension_declaration name: (identifier) @name) @definition.class
(mixin_declaration (identifier) @name) @definition.class
(enum_declaration name: (identifier) @name) @definition.enum
(type_alias (type_identifier) @name) @definition.type

[(method_signature) (declaration)] @transparent
(method_signature (function_signature name: (identifier) @name) @definition.method)
(method_signature (getter_signature name: (identifier) @name) @definition.method)
(method_signature (setter_signature name: (identifier) @name) @definition.method)
(declaration (function_signature name: (identifier) @name) @definition.method)
(function_signature name: (identifier) @name) @definition.function
