;; What a top-level Emacs Lisp form defines (docs/develop/packs.md, "The chunker's rules"). Written for drgnx; it replaces
;; the definer table of the old Lisp chunker. A form defines a symbol only at the top level of the file, so a `defun` in
;; a `let` is no symbol. The grammar reads `defun`, `defsubst`, `defmacro`, `defvar` and `defconst` as nodes of their
;; own; every other definer is a list whose first symbol names it, matched below by a `#any-of?` on that head.
;; The names a form makes only by convention (a struct's accessors, a mode's hook and map) are not symbols here.

; forms the grammar knows
(function_definition name: (symbol) @name) @definition.function
(macro_definition name: (symbol) @name) @definition.macro
(special_form "defvar" . (symbol) @name) @definition.variable
(special_form "defconst" . (symbol) @name) @definition.constant

; `(HEAD NAME ...)`
((list . (symbol) @_head . (symbol) @name) @definition.function
  (#any-of? @_head "cl-defun" "cl-iter-defun"))
((list . (symbol) @_head . (symbol) @name) @definition.macro
  (#any-of? @_head "cl-defmacro"))
((list . (symbol) @_head . (symbol) @name) @definition.variable
  (#any-of? @_head "defvar-local"))
((list . (symbol) @_head . (symbol) @name) @definition.custom
  (#any-of? @_head "defcustom"))
((list . (symbol) @_head . (symbol) @name) @definition.face
  (#any-of? @_head "defface"))
((list . (symbol) @_head . (symbol) @name) @definition.group
  (#any-of? @_head "defgroup"))
((list . (symbol) @_head . (symbol) @name) @definition.keymap
  (#any-of? @_head "defvar-keymap"))
((list . (symbol) @_head . (symbol) @name) @definition.generic
  (#any-of? @_head "cl-defgeneric"))
((list . (symbol) @_head . (symbol) @name) @definition.method
  (#any-of? @_head "cl-defmethod"))
((list . (symbol) @_head . (symbol) @name) @definition.mode
  (#any-of? @_head "define-minor-mode" "define-derived-mode"))

; `(HEAD 'NAME ...)`
((list . (symbol) @_head . (quote (symbol) @name)) @definition.alias
  (#any-of? @_head "defalias" "define-obsolete-function-alias"))
((list . (symbol) @_head . (quote (symbol) @name)) @definition.error
  (#any-of? @_head "define-error"))

; `(cl-defstruct NAME ...)` and `(cl-defstruct (NAME OPTIONS...) ...)`
((list . (symbol) @_head . (symbol) @name) @definition.struct
  (#any-of? @_head "cl-defstruct"))
((list . (symbol) @_head . (list . (symbol) @name)) @definition.struct
  (#any-of? @_head "cl-defstruct"))

; docstrings: `defun` and `defmacro` have a field; for the others it is the first string after the name and the
; arguments, the value or the options, as many atoms later as the form's shape says
(function_definition docstring: (string) @doc) @docowner
(macro_definition docstring: (string) @doc) @docowner
(special_form "defvar" . (symbol) . (_) . (string) @doc) @docowner
(special_form "defconst" . (symbol) . (_) . (string) @doc) @docowner
((list . (symbol) @_head . (_) . (_) . (string) @doc) @docowner
  (#any-of? @_head "cl-defun" "cl-iter-defun" "cl-defmacro" "cl-defgeneric" "defcustom" "defface" "defgroup" "defalias"
    "defvar-local"))
((list . (symbol) @_head . (_) . (string) @doc) @docowner
  (#any-of? @_head "define-minor-mode" "cl-defstruct"))
((list . (symbol) @_head . (_) . (_) . (_) . (string) @doc) @docowner
  (#any-of? @_head "define-derived-mode"))
