;; Fold ranges, written for drgnx.
[(function_declaration) (function_definition)] @fold.function
(type_definition) @fold.class
(comment) @fold.comment

[(do_statement) (while_statement) (repeat_statement) (if_statement) (for_statement) (table_constructor) (arguments)
 (parameters) (object_type)] @fold
