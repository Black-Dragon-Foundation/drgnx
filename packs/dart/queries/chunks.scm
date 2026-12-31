; What a top-level Dart statement defines. The grammar has a function's signature and its body side by side: @head and
; @tail make one span of the two.
([(function_signature) (getter_signature) (setter_signature) (method_signature)] @head . (function_body) @tail)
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
(getter_signature name: (identifier) @name) @definition.function
(setter_signature name: (identifier) @name) @definition.function
