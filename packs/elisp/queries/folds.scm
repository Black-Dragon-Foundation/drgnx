;; Fold ranges (docs/develop/packs.md, "Fold queries"): @fold.KIND captures and plain @fold (a block). A node folds from its
;; first line to its last; a node within one line is no range. Written for drgnx.

(function_definition) @fold.function
(macro_definition) @fold.function
