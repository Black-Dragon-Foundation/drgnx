---
name: drgnx-edit
description: How to change files: your Read, Edit and Write tools, never a sed, perl or python script for one file or a few. Use before any change to a file.
---

# Editing files

- Change a file with Read, then Edit (the exact old and new text), or Write for a new file.
- Never write a `sed -i`, `perl -pi` or `python3` script to change one file or a few, and never a heredoc into a
  project file: the shell hook refuses them.
- **One exception:** a codemod for one mechanical change across many files, where Edit would take dozens of calls.
  Keep the script out of the repository, run it once, read the resulting diff, fix any odd hunk with Edit, and name the
  codemod in the commit message.
- Never a compile-driven fixer (a script that patches each compiler error): type errors are fixed by hand.
