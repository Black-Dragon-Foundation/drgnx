# Source Control

The Source Control view shows the git repository of the open project's folder in the left dock. Open it with
`Ctrl Shift G` (VS Code keys) or `C-x g` (Emacs keys), or with the command **Source Control**. The status bar shows the
number of changed files beside the branch.

## What the view shows

- The branch, and how many commits it is behind (`↓`) and ahead (`↑`) of the branch it follows. A click on this row
  lists the branches; a click on a branch checks it out.
- **Publish** (a branch that follows none) or **Sync Changes** (pull, then push).
- The message field and the commit button. `Ctrl Enter` in the field commits.
- **Merge Changes**, **Staged Changes** and **Changes**. A click on a file opens it.
- **Commits**: the history of the checked-out branch, newest first.

## Actions

| On a file | What it does |
|---|---|
| `+` | Stage the file. On a file in conflict: mark it as resolved. |
| `−` | Unstage the file. |
| the back arrow | Discard the changes that are not staged. The row asks first. |

**Conflicts.** "Mark as resolved" and "stage all" ask first when a file still has git's conflict marks. A commit of
everything is refused while a file has a conflict, and names the files. **Undo the last commit** is refused on a merge
commit, because it would lose the merge.

When git or drgnx refuses an action of the view, the reason shows in the view. With the view not shown, it is a notice.

The section heads have the same actions for all their files. A file that git does not hold has no discard action.

With nothing staged, the commit button says **Commit all** and commits every change, also new files. With something
staged, it says how much and commits only that. If something became staged after the list was read, nothing is
committed: the reason shows, and the button then says what a new press takes. When a hook of the repository refuses the
commit of everything, the files stay unstaged.

Other commands are in the command palette: **Git: fetch**, **pull**, **push**, **stash**, **pop the stash**, **undo
the last commit** and **refresh**.

Remote commands never ask for a password in the editor: they use your credential helper and your ssh agent.

## The commit message

The message that you type is kept for each project: it is there again when the window comes back to the project,
and after a restart. It goes when the commit is made. "Delete a text" finds it, as it finds a message to an agent
that is not sent.

## Settings

- `scm.graph-commits`: how many commits the view lists at first.

## Limits of this version

- One repository: the one of the project's folder. Nested repositories and worktrees have no rows of their own.
- The commit message is one line.
- A click on a file opens the file, not a comparison with the last commit.
