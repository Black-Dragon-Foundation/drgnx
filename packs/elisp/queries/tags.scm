;; The definitions of `defun`, `defsubst` and `defmacro` (they give the folds): adapted from the tags query of
;; Wilfred/tree-sitter-elisp@0cbf0906d9ee707c8c109422fba9cdd17ae13dcf (queries/tags.scm, MIT; LICENSE-queries). The
;; reference patterns below are written for drgnx.
(function_definition name: (symbol) @name) @definition.function

;; Treat macros as function definitions for the sake of TAGS.
(macro_definition name: (symbol) @name) @definition.function

;; References: every symbol a file uses, except keywords, `&` markers, `nil` and the special forms and core macros
;; that no project defines.
((symbol) @name @reference.symbol
  (#not-match? @name "^[:&]")
  (#not-match? @name "^(nil|and|catch|cond|condition-case|dolist|dotimes|function|if|interactive|lambda|let|let[*]|or|pcase|prog1|prog2|progn|quote|save-current-buffer|save-excursion|save-restriction|setq|setq-default|unless|unwind-protect|when|while)$"))
