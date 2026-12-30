;; Adapted from the highlights of wharflab/tree-sitter-containerfile@1df9124b22a72dde8683aab6f762ff4857acfeab
;; (queries/highlights.scm). The upstream capture names property, label and spell have no colour in the editor, so each
;; pattern has a name that has one. 0 pattern(s) using another predicate or a non-portable regexp were left out.

[
  "FROM"
  "AS"
  "RUN"
  "CMD"
  "LABEL"
  "EXPOSE"
  "ENV"
  "ADD"
  "COPY"
  "ENTRYPOINT"
  "VOLUME"
  "USER"
  "WORKDIR"
  "ARG"
  "ONBUILD"
  "STOPSIGNAL"
  "HEALTHCHECK"
  "SHELL"
  "MAINTAINER"
  "CROSS_BUILD"
] @keyword

[
  ":"
  "@"
] @operator

(comment) @comment

(image_spec
  (image_tag
    ":" @punctuation.special)
  (image_digest
    "@" @punctuation.special))

[
  (double_quoted_string)
  (single_quoted_string)
  (json_string)
] @string

(heredoc_block) @string

[
  (heredoc_marker)
  (heredoc_end)
] @keyword.heredoc

(escape_sequence) @string.escape

(expansion
  [
    "$"
    "{"
    "}"
  ] @punctuation.special)

(expansion_operator) @operator

((variable) @constant
  (#match? @constant "^[A-Z][A-Z_0-9]*$"))

(arg_pair
  name: (unquoted_string) @type.property)

(env_pair
  name: (unquoted_string) @type.property)

(label_pair
  key: (_) @type.property)

(param
  name: (_) @type.property)

(mount_param
  name: (_) @type.property)

(mount_param_param) @type.property

(expose_port) @number
