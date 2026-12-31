# Work: the tasks of a project

Work shows the tasks of the open project, the same ones your agents use. It is a view of the left panel (`work.focus`,
`ctrl+shift+j`, Emacs `C-c w`) and a tab (**Open Work in a tab**).

## The list

One tree, with no limit of depth. A row says its state, its type, its title, who holds it and, for a task with parts,
how many are done. A parent shows the most urgent state below it, in the order: needs you, review, running, ready.
The line at the top names what waits for you; a click selects the next one.

| Key | Act |
|---|---|
| Up, Down | move |
| Right | show the parts; a second Right goes into the task |
| Left | hide the parts, or go to the parent |
| Enter | read the task |
| Backspace, Esc | back |
| `/` | filter |
| `n`, `a` | new task at this level, add a part |
| `y`, `u` | set the type, move under another task |
| `m`, `b` | list, board (in a tab) |
| `ctrl+z` | take back your last change in Work |

The filter finds words in the title, type, holder, labels and id. `type:bug`, `label:ui`, `held:claude` and
`is:ready` narrow it. The hits show flat, each with the path of its parents.

## One task

In a tab the task stands beside the list; in a narrow tab it stands in the place of the list. It shows its parents,
text, acceptance, parts, links and notes, with the buttons to add a part, set its type or title, move it, set it to
ready, review, done or dropped, and write a note. A task from a plan file is changed in that file, not here.

For the type, the state, the labels and the new parent, a list shows under the field. Typed words narrow it; a click
takes a line. A label that the task has shows as "Take off"; new words make a new label.

The board or the list, the open branches and the chosen task come back after a restart, in a tab and in the left panel.

Words in a field are kept until the hub takes them: after a refusal, when the window shows another project for a time,
and when the editor ends and starts again. A change that the hub did not answer goes again with the same key when you
press Enter, so it is made only once. "Delete a text" also finds these words.

## The board

A card is a task with no open part. The columns are true states: needs you, review, running, ready and done. The tasks
that wait for others are one line under them. A column shows at most 200 cards.

The hub writes every change: what shows is what it wrote. With no hub, what shows is what it last said.
