;; Fold ranges (docs/develop/packs.md, "Fold queries"), written for drgnx.
;; A function folds from its body: the grammar has the signature and the body side by side.
[(function_body) (function_expression)] @fold.function
[(class_definition) (mixin_declaration) (extension_declaration) (extension_type_declaration) (enum_declaration)]
 @fold.class
[(comment) (documentation_comment)] @fold.comment
(import_or_export) @fold.import

[(block) (class_body) (enum_body) (extension_body) (switch_block) (list_literal) (set_or_map_literal) (arguments)
 (formal_parameter_list)] @fold
