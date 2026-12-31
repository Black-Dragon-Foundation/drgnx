# Markdown (contributors)

`app/src/markdown.rs` is the one reader of Markdown in the editor. It makes rows (`Block`), each with the lines of the
source that it came from, its quote depth and the word of a GitHub note. A row is bounded (2000 letters, 40 lines), so
a list lays out only the rows in view. It loads nothing and runs nothing: a picture and a link are words and an
address, and HTML is its own text. What an agent said (`app/src/agents/words.rs`) uses it.
